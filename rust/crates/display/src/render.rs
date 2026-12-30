use crate::{
    canvas::{Color, BLACK, WHITE},
    layout::*,
    text::Text,
    Art, Frame, Layout, Page, Pairing, Row, Theme,
};
use qrcodegen::QrCode;
pub(crate) mod link;
#[cfg(feature = "stream-startup")]
pub(crate) mod startup;

// Logical sizes at 1280 x 720. See rust/DESIGN.md for the pinned reference.
const TITLE: usize = 28;
pub(crate) const ITEM: usize = 22;
pub(crate) const MESSAGE_WIDTH: usize = 1232 - 48 - 2 * 18 - 8;
/// The same row beside the sidebar.
pub(crate) const TAB_MESSAGE_WIDTH: usize = MESSAGE_WIDTH + 48 - SIDEBAR_WIDTH - 24;
const ITEM_SIZES: &[usize] = &[ITEM, 20, 18];
const DIALOG: usize = 24;

// AriaNX applyAriaTheme and the pinned Borealis light palette.
#[derive(Clone, Copy)]
struct Palette {
    surface: Color,
    sidebar: Color,
    focus: Color,
    ring: Color,
    accent: Color,
    button: Color,
    text: Color,
    muted: Color,
    separator: Color,
}
const PINK: Palette = Palette {
    surface: [255, 209, 226, 255],
    sidebar: [250, 188, 212, 255],
    focus: [255, 228, 238, 255],
    ring: BLACK,
    accent: BLACK,
    button: [244, 152, 188, 255],
    text: BLACK,
    muted: [72, 48, 60, 255],
    separator: [72, 48, 60, 255],
};
const DARK: Palette = Palette {
    surface: [45, 45, 45, 255],
    sidebar: [38, 38, 38, 255],
    focus: [61, 68, 68, 255],
    ring: [0, 232, 213, 255],
    accent: [59, 245, 218, 255],
    button: [66, 66, 66, 255],
    text: WHITE,
    muted: [202, 202, 202, 255],
    separator: [104, 104, 104, 255],
};
const GREY: Palette = Palette {
    surface: [235, 235, 235, 255],
    sidebar: [240, 240, 240, 255],
    focus: [252, 255, 248, 255],
    ring: [13, 182, 213, 255],
    accent: [49, 79, 235, 255],
    button: WHITE,
    text: [45, 45, 45, 255],
    muted: [110, 110, 110, 255],
    separator: [208, 208, 208, 255],
};

// The desktop app's colors, from rust/gpui/src/theme.rs.
const ARIA_DARK: Palette = Palette {
    surface: [33, 34, 41, 255],
    sidebar: [51, 53, 62, 255],
    focus: [53, 48, 71, 255],
    ring: [194, 181, 255, 255],
    accent: [194, 181, 255, 255],
    button: [51, 53, 62, 255],
    text: [243, 242, 247, 255],
    muted: [166, 169, 186, 255],
    separator: [51, 53, 62, 255],
};

// Keep the same violet roles on light surfaces, including a dark enough
// accent for small labels and the active tab.
const ARIA_LIGHT: Palette = Palette {
    surface: [248, 247, 252, 255],
    sidebar: [236, 234, 245, 255],
    focus: [228, 220, 255, 255],
    ring: [98, 66, 191, 255],
    accent: [89, 55, 177, 255],
    button: WHITE,
    text: [34, 31, 45, 255],
    muted: [85, 81, 105, 255],
    separator: [212, 208, 228, 255],
};

impl Palette {
    fn for_theme(theme: Theme) -> Self {
        match theme {
            Theme::AriaDark => ARIA_DARK,
            Theme::AriaLight => ARIA_LIGHT,
            Theme::Pink => PINK,
            Theme::BorealisGrey => GREY,
            Theme::SwitchDark => DARK,
        }
    }
}

/// Surface, text, muted text and separator, for content drawn over a page.
pub fn theme_colors(theme: Theme) -> [[u8; 4]; 4] {
    let p = Palette::for_theme(theme);
    [p.surface, p.text, p.muted, p.separator]
}

pub(crate) fn text_color(theme: Theme) -> Color {
    Palette::for_theme(theme).text
}

// Match resources/xml/activity/main.xml. The launcher's JPEG has an opaque
// background. Keep the PNG's alpha until the header is drawn over its theme.
static LOGO: std::sync::LazyLock<Art> = std::sync::LazyLock::new(|| {
    Art::png(include_bytes!("../../../../resources/img/moonlight_96.png")).unwrap()
});
const HEADER_ICON: Rect = Rect(44, 16, 60, 60);

fn header_icon(mode: crate::Mode) -> &'static Art {
    use crate::Mode;
    use std::sync::LazyLock;

    static HANDHELD: LazyLock<Art> =
        LazyLock::new(|| filter_logo(Mode::Handheld.scale(HEADER_ICON.2)));
    static DOCKED: LazyLock<Art> = LazyLock::new(|| filter_logo(Mode::Docked.scale(HEADER_ICON.2)));
    match mode {
        Mode::Handheld => &HANDHELD,
        Mode::Docked => &DOCKED,
    }
}

fn filter_logo(side: usize) -> Art {
    LOGO.filtered_cover(side, side)
}

pub struct Renderer {
    palette: Palette,
    pub(crate) text: Text,
    star: Art,
    play: Art,
}

impl Default for Renderer {
    fn default() -> Self {
        Self {
            palette: Palette::for_theme(Theme::default()),
            text: Text::default(),
            star: Art::png(include_bytes!("../../../../resources/img/star.png")).unwrap(),
            play: Art::png(include_bytes!("../../../../resources/img/play.png")).unwrap(),
        }
    }
}

fn panel(f: &mut Frame, r: Rect, fill: Color, edge: usize) {
    f.fill(r, BLACK);
    f.fill(r.inset(edge), fill)
}

fn rounded_panel(f: &mut Frame, r: Rect, fill: Color, radius: usize, edge: usize) {
    f.rounded(r, radius, BLACK);
    f.rounded(r.inset(edge), radius - edge, fill);
}

fn highlight(palette: Palette, f: &mut Frame, r: Rect, radius: usize) {
    // A short fading shadow fits in the gap before the next item.
    for (dy, alpha) in [42, 24, 10].into_iter().enumerate() {
        let inset = radius + dy;
        f.shade(
            Rect(r.0 + inset, r.1 + r.3 + dy, r.2 - 2 * inset, 1),
            [0, 0, 0, alpha],
        );
    }
    f.rounded(r, radius, palette.ring);
    f.rounded(r.inset(4), radius - 4, palette.focus);
}

impl Renderer {
    /// Lists and grids clear the target. Overlays dim the supplied opaque
    /// background in place, so a video owner can composite without a window.
    pub fn draw(&mut self, f: &mut Frame, page: &Page) {
        self.draw_with_header(f, page, 0);
    }

    /// A separate video layer starts black. Dimming black a second time
    /// leaves every pixel unchanged, so skip the full-canvas RGB pass.
    pub fn draw_video_layer(&mut self, f: &mut Frame, page: &Page) {
        if !page.mouse_hints {
            f.fill(Rect(0, 0, 1280, 720), [0, 0, 0, 160]);
        }
        self.draw_page(f, page, 0, true);
    }

    /// Repaint only the opaque menu panel on a canvas from draw_video_layer.
    /// Everything beside the panel keeps its pixels. The page must be an
    /// ordinary overlay, without a dialog or mouse hints on either draw.
    pub fn draw_video_panel(&mut self, f: &mut Frame, page: &Page) {
        self.draw_page(f, page, 0, true);
    }

    /// Reserve the right side of the title bar without moving any hitboxes.
    pub(crate) fn draw_with_header(&mut self, f: &mut Frame, page: &Page, reserve: usize) {
        self.draw_page(f, page, reserve, false);
    }

    fn draw_page(&mut self, f: &mut Frame, page: &Page, reserve: usize, black_layer: bool) {
        self.palette = Palette::for_theme(page.theme);
        if page.mouse_hints {
            // Keyboard is already in the localized footer.
            f.rgba_mut().fill(0);
            f.fill(Rect(0, 660, 1280, 60), [18, 22, 28, 222]);
            let mut x = 14;
            let footer = crate::hints::mouse_footer(page);
            for (label, width) in [(page.title.as_str(), 140), (footer.as_str(), 230)]
                .into_iter()
                .chain(
                    page.rows
                        .iter()
                        .skip(1)
                        .zip([105, 110, 190, 170, 165, 150])
                        .map(|(row, w)| (row.label.as_str(), w)),
                )
            {
                let size = self.text.fit(f, width - 8, label, &[18, 16, 14]);
                self.text.draw(
                    f,
                    Rect(x, 660, width - 8, 60),
                    label,
                    size,
                    [255, 255, 255, 255],
                );
                x += width;
            }
            return;
        }
        if let Some(link) = &page.link {
            self.draw_link(f, page, link);
            return;
        }
        self.draw_background(f, page, reserve, black_layer);
        if let Some(pairing) = &page.pairing {
            self.pairing(f, pairing, page.theme);
        }
    }

    fn draw_header(&mut self, f: &mut Frame, page: &Page, reserve: usize) {
        f.fill(Rect(0, 0, 1280, 720), self.palette.surface);
        f.image(HEADER_ICON, header_icon(f.mode));
        self.text.draw(
            f,
            Rect(124, 8, 1106 - reserve.min(1105), 74),
            &page.title,
            TITLE,
            self.palette.text,
        );
        let line = match page.theme {
            Theme::AriaDark | Theme::AriaLight => self.palette.separator,
            _ => self.palette.text,
        };
        f.fill(Rect(40, 88, 1200, 2), line);
        f.fill(Rect(40, 646, 1200, 2), line);
        crate::hints::draw(&mut self.text, f, page);
    }

    fn draw_background(&mut self, f: &mut Frame, page: &Page, reserve: usize, black_layer: bool) {
        let overlay = page.layout == Layout::Overlay;
        if overlay {
            if !black_layer {
                f.dim();
            }
            panel(f, PANEL, self.palette.surface, 3);
            if page.tabs.is_empty() {
                let title_size = self
                    .text
                    .fit(f, 460, &page.title, &[TITLE, 24, ITEM, 20, 18]);
                self.text.draw(
                    f,
                    Rect(62, 48, 460, 60),
                    &page.title,
                    title_size,
                    self.palette.text,
                );
            } else {
                // The tabs name the page, so they take the title's place.
                for (i, r) in page.overlay_tabs() {
                    let label = &page.tabs[i];
                    let active = page.current_tab() == i;
                    if active {
                        f.rounded(r, 11, self.palette.focus);
                        f.fill(
                            Rect(r.0 + 12, r.1 + r.3 - 5, r.2 - 24, 4),
                            self.palette.accent,
                        );
                    }
                    let size = self.text.fit(f, r.2 - 8, label, &[20, 18, 16, 14]);
                    self.text
                        .centered(f, r.inset(4), label, size, self.palette.text);
                }
            }
            if !page.note.is_empty() {
                let size = self.text.fit(f, 460, &page.note, &[20, 18, 16]);
                self.text.draw(
                    f,
                    Rect(62, 106, 460, 26),
                    &page.note,
                    size,
                    self.palette.muted,
                );
            }
            crate::hints::draw(&mut self.text, f, page);
        } else {
            self.draw_header(f, page, reserve);
            if page.tabs_visible() {
                f.fill(Rect(0, 90, SIDEBAR_WIDTH, 556), self.palette.sidebar);
                if let Some(p) = page.tab_scroll() {
                    f.scroll(122, 612, p.offset);
                }
                for (i, r) in page.tab_boxes() {
                    if page.sidebar_separator == Some(i) {
                        f.fill(
                            Rect(r.0 + 12, r.1.saturating_sub(3), r.2 - 24, 2),
                            self.palette.muted,
                        );
                    }
                    let active = page.current_tab() == i;
                    if page.scroll.is_none() && page.focused_tab() == Some(i) {
                        highlight(self.palette, f, r, 11);
                    } else if active {
                        f.rounded(r, 11, self.palette.focus);
                    }
                    if active {
                        f.fill(Rect(r.0 + 8, r.1 + 9, 4, r.3 - 18), self.palette.accent);
                    }
                    self.text.draw(
                        f,
                        Rect(r.0 + 24, r.1, r.2 - 34, r.3),
                        &page.tabs[i],
                        ITEM,
                        self.palette.text,
                    );
                }
                f.scroll(0, 720, 0);
            }
            if page.layout == Layout::List {
                if let Some(code) = &page.qr {
                    qr(f, code)
                }
            }
        }

        if let Some(p) = page.content_scroll() {
            let (top, end) = if overlay {
                (page.overlay_rows().0, 613)
            } else if page.library.is_empty() {
                (
                    110,
                    if page.layout == Layout::List {
                        635
                    } else {
                        638
                    },
                )
            } else if matches!(page.library.first(), Some((_, Line::Bar))) {
                // The profile bar scrolls out before the first grid row.
                // Never expose a sliver of a third row between viewports.
                let bar = if p.bottom == 2 {
                    64usize.saturating_sub(p.offset)
                } else {
                    0
                };
                (100, 100 + bar + 2 * 234)
            } else {
                let header = usize::from(page.library[p.bottom].1 == Line::Host) * 36;
                (100, 100 + 36 + 2 * 234 + header)
            };
            f.scroll(top, end, p.offset);
        }
        // Slots of one long text share a single highlight and even line spacing.
        let block = |i: usize| -> std::ops::RangeInclusive<usize> {
            let (mut first, mut last) = (i, i);
            while first > 0 && page.rows[first - 1].continued {
                first -= 1;
            }
            while last + 1 < page.rows.len() && page.rows[last].continued {
                last += 1;
            }
            first..=last
        };
        let focus = page
            .selected()
            .filter(|_| page.scroll.is_none() && page.focused_tab().is_none())
            .filter(|&i| !page.rows[i].disabled || page.rows.iter().any(|r| !r.disabled));
        let focus_block = focus.map(block).filter(|b| b.start() != b.end());
        if let Some(b) = &focus_block {
            let mut area: Option<Rect> = None;
            for (i, r) in page.boxes().filter(|(i, _)| b.contains(i)) {
                let mut h = r.3;
                if i == *b.end() && !page.rows[i].label.contains('\n') {
                    h -= r.3 / 2;
                }
                area = Some(area.map_or(Rect(r.0, r.1, r.2, h), |a| {
                    Rect(a.0, a.1, a.2, r.1 + h - a.1)
                }));
            }
            if let Some(Rect(x, y, w, h)) = area {
                // Use the gaps between rows as padding.
                let area = Rect(x, y - 3, w, h + 6);
                highlight(self.palette, f, area, 11);
            }
        }
        for (i, r) in page.boxes() {
            let row = &page.rows[i];
            if page.layout == Layout::List && (row.continued || i > 0 && page.rows[i - 1].continued)
            {
                let framed = focus_block.as_ref().is_some_and(|b| b.contains(&i));
                self.paragraph(f, r, row, framed);
                continue;
            }
            let focused = focus == Some(i);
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
                    self.text
                        .draw(f, header, &row.detail, size, self.palette.text);
                }
                self.tile(f, r, row, focused, favorite);
            } else {
                self.line(f, r, row, focused, page.is_slider(i));
            }
        }
        f.scroll(0, 720, 0);
        let lines = page.visible_lines();
        let total = page.total_lines();
        if total > lines {
            let (x, h) = if overlay { (534, 486) } else { (1244, 520) };
            let thumb = (h * lines / total).max(12);
            let fraction = page
                .content_scroll()
                .map_or(0., |p| p.offset as f32 / p.pitch(page) as f32);
            let progress = (page.bottom_line().saturating_sub(page.min_bottom()) as f32 + fraction)
                / (total - page.min_bottom() - 1) as f32;
            f.fill(Rect(x, 112, 5, h), self.palette.sidebar);
            f.fill(
                Rect(x, 112 + (progress * (h - thumb) as f32) as usize, 5, thumb),
                self.palette.text,
            );
        }
        if let Some(dialog) = page
            .confirmation
            .as_ref()
            .filter(|_| page.pairing.is_none())
        {
            f.dim();
            rounded_panel(f, Rect(302, 213, 676, 292), self.palette.surface, 14, 3);
            for (i, line) in dialog.message.lines().take(3).enumerate() {
                self.text.draw(
                    f,
                    Rect(332, 242 + i * 46, 616, 46),
                    line,
                    DIALOG,
                    self.palette.text,
                );
            }
            if page.save_touch {
                rounded_panel(f, THIRD_ANSWER, self.palette.button, 10, 2);
            }
            rounded_panel(f, CANCEL, self.palette.focus, 10, 2);
            rounded_panel(f, ACCEPT, self.palette.button, 10, 2);
            crate::hints::confirmation(&mut self.text, f, page, dialog);
        }
    }

    fn pairing(&mut self, f: &mut Frame, pairing: &Pairing, theme: Theme) {
        let (bounds, cancel) = pairing.bounds();
        let Rect(x, y, w, h) = bounds;
        f.dim();
        f.shade(Rect(x, y + h, w, 8), [0, 0, 0, 64]);
        panel(f, bounds, self.palette.focus, 2);

        let title = Rect(x + 32, y + 24, w - 64, 54);
        if self.text.fit(f, title.2, &pairing.host, &[24]) < 24 {
            // Keep unusually long hostnames legible by ellipsizing them.
            self.text
                .draw(f, title, &pairing.host, 24, self.palette.text);
        } else {
            self.text
                .centered(f, title, &pairing.host, TITLE, self.palette.text);
        }
        self.text.centered(
            f,
            Rect(x + 32, y + 80, w - 64, 44),
            &pairing.instruction,
            DIALOG,
            self.palette.muted,
        );
        for (i, digit) in pairing.pin.chars().take(4).enumerate() {
            let cell = Rect(430 + i * 108, y + 144, 96, 116);
            f.fill(
                cell,
                match theme {
                    Theme::AriaDark => self.palette.surface,
                    Theme::SwitchDark => DARK.button,
                    _ => WHITE,
                },
            );
            f.fill(
                Rect(cell.0, cell.1 + cell.3, cell.2, 4),
                if matches!(
                    theme,
                    Theme::BorealisGrey | Theme::AriaDark | Theme::AriaLight
                ) {
                    self.palette.accent
                } else {
                    self.palette.button
                },
            );
            self.text.centered(
                f,
                cell,
                digit.encode_utf8(&mut [0; 4]),
                108,
                self.palette.text,
            );
        }

        panel(f, cancel, self.palette.button, 2);
        let glyph = if pairing.back == 'A' {
            '\u{e0e0}'
        } else {
            '\u{e0e1}'
        };
        self.text.centered(
            f,
            cancel.inset(12),
            &format!("{glyph}  {}", pairing.cancel),
            ITEM,
            self.palette.text,
        );
    }

    /// One slot of a text that spans several. Lines keep an even pitch
    /// across slots, with a rule only where the text ends.
    fn paragraph(&mut self, f: &mut Frame, r: Rect, row: &Row, framed: bool) {
        let Rect(x, y, w, h) = r;
        if !row.continued && !framed {
            f.fill(Rect(x + 6, y + h - 1, w - 12, 1), self.palette.separator);
        }
        let color = if row.disabled {
            self.palette.muted
        } else {
            self.palette.text
        };
        let pitch = (h + 6) / 2;
        for (i, line) in row.label.splitn(2, '\n').enumerate() {
            let area = Rect(x + 18, y + 2 + i * pitch, w - 44, h - pitch);
            self.text.draw(f, area, line, ITEM, color);
        }
    }

    fn line(&mut self, f: &mut Frame, r: Rect, row: &Row, focused: bool, slider: bool) {
        let Rect(x, y, w, h) = r;
        if !row.buttons.is_empty() {
            self.button_row(f, r, row, focused);
            return;
        }
        if focused {
            highlight(self.palette, f, r, 11)
        } else {
            f.fill(Rect(x + 6, y + h - 1, w - 12, 1), self.palette.separator)
        }
        let color = if row.disabled {
            self.palette.muted
        } else {
            self.palette.text
        };
        let mut left = x + 18;
        if let Some(art) = &row.art {
            f.image(Rect(left, y + 8, 56, h - 16), art);
            left += 68;
        }
        let end = x + w - 18;
        let mut bounds = Rect(left, y + 4, end - left, h - 8);
        if w > PANEL.2 && !row.help.is_empty() {
            // The label and value share the upper line, so the help can use
            // the full width without running into the value.
            let area = Rect(left, y + 37, bounds.2, 25);
            let size = self.text.fit(f, area.2, &row.help, &[18]);
            self.text.draw(f, area, &row.help, size, self.palette.muted);
            bounds = Rect(left, y + 6, bounds.2, 32);
        }
        if w <= PANEL.2 {
            self.overlay_row(f, bounds, row, color);
        } else if row.detail.is_empty() && row.label.contains('\n') {
            let half = bounds.3 / 2;
            for (i, line) in row.label.splitn(2, '\n').enumerate() {
                let area = Rect(left, bounds.1 + i * half, bounds.2 - 8, half);
                self.text.draw(f, area, line, ITEM, color);
            }
        } else {
            let mut detail = if row.detail.is_empty() {
                0
            } else {
                bounds.2 * 45 / 100
            };
            if detail > 0 {
                // A long value may use the room its label leaves free.
                let logical = |text: &mut Text, value: &str| {
                    text.run_width(value, f.mode.scale(ITEM)) * 100 / f.mode.scale(100) + 24
                };
                let value = logical(&mut self.text, &row.detail);
                let label = logical(&mut self.text, &row.label);
                if value > detail {
                    detail = value.min((bounds.2 - 8).saturating_sub(label).max(detail));
                }
            }
            let room = bounds.2 - detail - 8;
            // Shrink a long label a little before cutting it off.
            let size = self.text.fit(f, room, &row.label, &[ITEM, 20, 18]);
            self.text.draw(
                f,
                Rect(left, bounds.1, room, bounds.3),
                &row.label,
                size.max(18),
                color,
            );
            if detail > 0 {
                self.text.draw(
                    f,
                    Rect(end - detail, bounds.1, detail, bounds.3),
                    &row.detail,
                    ITEM,
                    color,
                );
            }
        }
        if let Some(percent) = row.percent {
            let mut track = r.track(row.art.is_some());
            f.fill(track, self.palette.sidebar);
            track.2 = track.2 * usize::from(percent.min(100)) / 100;
            f.fill(track, self.palette.accent);
            if slider {
                f.fill(
                    Rect(track.0 + track.2 - 6, track.1 - 4, 12, 12),
                    self.palette.text,
                );
            }
        }
    }

    fn button_row(&mut self, f: &mut Frame, r: Rect, row: &Row, focused: bool) {
        let color = if row.disabled {
            self.palette.muted
        } else {
            self.palette.text
        };
        for (i, b) in Page::button_boxes(r, row.buttons.len()).enumerate() {
            if focused && row.button == i {
                highlight(self.palette, f, b, 11);
            } else {
                f.rounded(b, 11, self.palette.separator);
                f.rounded(b.inset(2), 9, self.palette.button);
            }
            let label = &row.buttons[i];
            let size = self.text.fit(f, b.2 - 12, label, &[ITEM, 20, 18]);
            self.text.centered(f, b.inset(4), label, size, color);
        }
    }

    // Overlay rows share the panel width. Measure in physical pixels so the
    // docked font's rounded advances match the eventual draw exactly.
    fn overlay_row(&mut self, f: &mut Frame, bounds: Rect, row: &Row, color: Color) {
        let Rect(x, y, w, h) = f.physical(bounds);
        let gap = f.mode.scale(12);
        let mut label = Rect(x, y, w, h);
        if row.percent.is_some() {
            // Keep descenders above the slider and its thumb.
            label.3 -= f.mode.scale(11);
        }
        if !row.detail.is_empty() {
            let natural = self.text.run_width(&row.label, f.mode.scale(ITEM));
            let value = self.text.run_width(&row.detail, f.mode.scale(ITEM));
            let mut detail = label;
            if row.percent.is_none() && natural + gap + value > w {
                // Give descriptions and long translated labels a full line
                // each before reducing either font size.
                label.3 = f.mode.scale(30);
                detail.1 += label.3;
                detail.3 -= label.3;
            } else {
                // A slider also has to fit its track. Preserve its numeric
                // value and leave room for a localized label.
                detail.2 = value.min(w - gap - natural.min(w / 2));
                detail.0 += w - detail.2;
                label.2 = w - gap - detail.2;
            }
            let px = self.text.run_size(f, detail.2, &row.detail, ITEM_SIZES);
            self.text.draw_run(f, detail, &row.detail, px, color);
        }
        let px = self.text.run_size(f, label.2, &row.label, ITEM_SIZES);
        self.text.draw_run(f, label, &row.label, px, color);
    }

    fn tile(&mut self, f: &mut Frame, r: Rect, row: &Row, focused: bool, section: bool) {
        let Rect(x, y, w, h) = r;
        // Put the 4px focus ring outside the cover so its crop stays fixed.
        if focused && row.art.is_some() {
            highlight(self.palette, f, Rect(x - 4, y - 4, w + 8, h + 8), 16);
        } else if focused {
            highlight(self.palette, f, r, 15);
        } else {
            rounded_panel(f, r, self.palette.sidebar, 12, 1);
        }
        let detail_h = if section || row.detail.is_empty() {
            0
        } else {
            32
        };
        if let Some(art) = &row.art {
            f.cover(r, art, 12, 54 + detail_h);
        } else {
            // Keep the entire square logo visible until the cover arrives.
            f.image(Rect(x, y, w, h - 54 - detail_h), &LOGO);
            f.rounded(
                Rect(x + 6, y + h - 54 - detail_h, w - 12, 48 + detail_h),
                9,
                [0, 0, 0, 160],
            );
        }
        if row.disabled {
            f.rounded(r.inset(6), 9, [74, 74, 74, 160]);
        }
        if !row.hide_star {
            let badge = star(r);
            if row.favorite {
                f.image(badge.inset(4), &self.star);
            } else {
                f.rounded(badge.inset(6), 8, self.palette.focus);
                self.text
                    .draw(f, badge.inset(9), "☆", 32, self.palette.muted);
            }
        }
        if row.running {
            f.image(Rect(x + 10, y + 12, 44, 44), &self.play)
        }
        if detail_h != 0 {
            let size = self.text.detail_size(f, w - 28, &row.detail).min(20);
            self.text.draw(
                f,
                Rect(x + 14, y + h - 41, w - 28, 32),
                &row.detail,
                size,
                WHITE,
            );
        }
        let size = self.text.fit(f, w - 28, &row.label, &[26, 23, 20, 18]);
        self.text.draw(
            f,
            Rect(x + 14, y + h - 52 - detail_h, w - 28, 44),
            &row.label,
            size,
            if row.disabled {
                self.palette.surface
            } else {
                WHITE
            },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mode;

    // Compare the painted pixels with full-size runs. A long label beside a
    // toggle and a long value beside a short label both need the unused space.
    #[test]
    fn update_messages_wrap_inside_rows_and_keep_long_paths_intact() {
        let path = "Wé".repeat(180);
        let rows = Row::message_rows(&path);
        assert!(rows.len() > 1);
        assert!(rows[0].label.contains('\n'));
        assert_eq!(
            rows.iter()
                .flat_map(|r| r.label.lines())
                .collect::<String>(),
            path
        );
        let page = Page::rows("Download verified", rows);
        let mut renderer = Renderer::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut frame = Frame::new(mode);
            renderer.draw(&mut frame, &page);
            for (index, bounds) in page.boxes() {
                let row = &page.rows[index];
                assert!(row.disabled && row.label.lines().count() <= 2);
                for line in row.label.lines() {
                    let px = mode.scale(ITEM);
                    let dots = renderer.text.run_width("...", px);
                    assert!(renderer.text.run_width(line, px) + dots <= mode.scale(bounds.2 - 44));
                }
            }
        }
    }

    #[test]
    fn a_long_paragraph_is_one_item() {
        assert!(Row::message_rows("Short").iter().all(|r| !r.continued));
        let mut rows = vec![Row::new("Cancel")];
        rows.extend(Row::message_rows(&"word ".repeat(100)));
        let end = rows.len() - 1;
        assert!(end > 2 && end < 6);
        assert!(rows[1..end].iter().all(|r| r.continued) && !rows[end].continued);
        rows.push(Row::new("Install"));
        let mut page = Page::rows("Update", rows);
        page.theme = Theme::Pink;
        // One press reaches the whole paragraph and one press leaves it.
        let (up, down) = (1 << 13, 1 << 15);
        for (key, at) in [(down, end), (down, end + 1), (up, end), (up, 0)] {
            page.buttons(key);
            assert_eq!(page.selected, at);
        }
        page.selected = end;
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut frame = Frame::new(mode);
            Renderer::default().draw(&mut frame, &page);
            let stride = mode.dimensions().0;
            let pixel = |x, y| {
                let at = (mode.scale(y) * stride + mode.scale(x)) * 4;
                frame.rgba()[at..at + 3].to_vec()
            };
            let slots: Vec<_> = page.boxes().map(|(_, r)| r).collect();
            // No rule and no border where two slots meet, only the fill.
            for r in &slots[1..end] {
                for y in r.1 + r.3 - 2..r.1 + 77 {
                    assert_eq!(pixel(900, y), PINK.focus[..3], "{mode:?} {y}");
                }
            }
            assert_eq!(pixel(900, slots[1].1 - 1), PINK.ring[..3]);
        }
    }

    #[test]
    fn a_paragraph_taller_than_the_screen_scrolls_through_every_slot() {
        // Item 0, a paragraph in 1..=20, then item 21.
        let next = |i, up| crate::step(i, 22, up, |i| (1..20).contains(&i));
        let walk = |mut i, up| {
            let mut seen = vec![i];
            while next(i, up) != i {
                i = next(i, up);
                seen.push(i);
            }
            seen
        };
        let down: Vec<_> = [0].into_iter().chain(7..=21).collect();
        assert_eq!(walk(0, false), down);
        assert_eq!(walk(21, true), down.into_iter().rev().collect::<Vec<_>>());
    }

    #[test]
    fn help_sits_under_the_label_inside_the_same_row() {
        let mut plain = Row::new("Use triple buffering");
        plain.detail = "On".into();
        let mut helped = plain.clone();
        // Longer than the label column, so it must pass below the value.
        helped.help = "Help text that runs past the label and below the value.".into();
        let mut page = Page::rows("Settings", [Row::new("Above"), helped, Row::new("Below")]);
        page.theme = Theme::Pink;
        page.tabs = vec!["Performance".into()];
        page.selected = 1;
        let boxes: Vec<_> = page.boxes().map(|(_, r)| r).collect();
        let r = boxes[1];
        // The help is part of the toggle's touch target, not a row of its own.
        for y in [r.1 + 2, r.1 + 20, r.1 + 50, r.1 + r.3 - 2] {
            for x in [r.0 + 20, r.0 + r.2 - 20] {
                assert_eq!(page.hit_test(x, y), Some(crate::Action::Activate(1)));
            }
        }
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut renderer = Renderer::default();
            let mut frame = Frame::new(mode);
            renderer.draw(&mut frame, &page);
            let px = mode.scale(18);
            let width = renderer.text.run_width(&page.rows[1].help, px);
            assert!(width < mode.scale(r.2 - 36));
            let stride = mode.dimensions().0;
            // Text pixels inside one band of the focused row.
            let ink = |top, bottom| {
                (mode.scale(top)..mode.scale(bottom))
                    .flat_map(|y| {
                        (mode.scale(r.0 + 12)..mode.scale(r.0 + r.2 - 12)).map(move |x| (x, y))
                    })
                    .filter(|(x, y)| {
                        let at = (y * stride + x) * 4;
                        frame.rgba()[at..at + 3] != PINK.focus[..3]
                    })
                    .count()
            };
            assert!(ink(r.1 + 8, r.1 + 36) > 0 && ink(r.1 + 40, r.1 + 60) > 0);
            // Clear of the focus ring at both edges.
            assert_eq!(ink(r.1 + 5, r.1 + 8), 0, "{mode:?}");
            assert_eq!(ink(r.1 + 62, r.1 + r.3 - 4), 0, "{mode:?}");
            // The neighbours keep their full height and place.
            page.rows[1] = plain.clone();
            assert!(page.boxes().map(|(_, b)| b.1).eq(boxes.iter().map(|b| b.1)));
            page.rows[1].help = "Help text that runs past the label and below the value.".into();
        }
    }

    #[test]
    fn overlay_shares_width_without_shrinking_or_truncating_either_column() {
        let mut renderer = Renderer::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            for (label, value, stacked) in [
                ("Volume amplification", "Off", false),
                ("Low-latency pacing", "On", false),
                ("More", "Shortcuts and mouse speed", false),
                ("Pointer mode", "Direct mouse", false),
                (
                    "Host shortcuts",
                    "Send keyboard shortcuts to the host",
                    true,
                ),
                (
                    "Server commands",
                    "Run a command advertised by the server",
                    true,
                ),
            ] {
                let mut page = Page::rows("Options", [Row::new(label)]);
                page.theme = Theme::Pink;
                page.layout = Layout::Overlay;
                page.rows[0].detail = value.into();
                let mut frame = Frame::new(mode);
                renderer.draw(&mut frame, &page);
                let bounds = frame.physical(Rect(72, 120, 438, 57));
                let Rect(x, y, w, h) = bounds;
                let title = mode.scale(22);
                let detail = if renderer.text.run_width(value, mode.scale(22)) > w {
                    assert!(stacked);
                    mode.scale(20)
                } else {
                    mode.scale(22)
                };
                let right = renderer.text.run_width(value, detail);
                let (label_area, value_area) = if stacked {
                    let split = mode.scale(30);
                    (Rect(x, y, w, split), Rect(x, y + split, w, h - split))
                } else {
                    (bounds, Rect(x + w - right, y, right, h))
                };
                assert!(renderer.text.run_width(label, title) <= label_area.2);
                assert!(right <= value_area.2);
                let mut expected = Frame::new(mode);
                expected.fill_px(bounds, PINK.focus);
                renderer
                    .text
                    .draw_run(&mut expected, label_area, label, title, BLACK);
                renderer
                    .text
                    .draw_run(&mut expected, value_area, value, detail, BLACK);
                let stride = mode.dimensions().0;
                for line in y..y + h {
                    let offset = (line * stride + x) * 4;
                    let range = offset..offset + w * 4;
                    assert!(
                        frame.rgba()[range.clone()] == expected.rgba()[range],
                        "{label}, {mode:?}, line {line}"
                    );
                }
            }
        }
    }
}
