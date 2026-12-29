//! Graphical bottom bar. Keep the original strings for console output.
use crate::{
    canvas::BLACK,
    layout::{Rect, ACCEPT, BACK, CANCEL, THIRD_ANSWER},
    text::Text,
    Confirmation, Frame, Layout, Mode, Page,
};

// Borealis Hint::getKeyIcon, using the bundled Switch icon font.
// Settings and in-game controls already supply physical captions. Only
// pages supplying logical captions request the extra swap here.
fn legend(key: &str, [ab, xy]: [bool; 2]) -> Option<&'static str> {
    Some(match key {
        "A" if ab => "\u{e0e1}",
        "B" if ab => "\u{e0e0}",
        "X" if xy => "\u{e0e3}",
        "Y" if xy => "\u{e0e2}",
        "A" => "\u{e0e0}",
        "B" => "\u{e0e1}",
        "X" => "\u{e0e2}",
        "Y" => "\u{e0e3}",
        "L" => "\u{e0e4}",
        "R" => "\u{e0e5}",
        "ZL" => "\u{e0e6}",
        "ZR" => "\u{e0e7}",
        "+" => "\u{e0ef}",
        "-" | "−" => "\u{e0f0}",
        "L3" => "\u{e104}",
        "R3" => "\u{e105}",
        "L/R" => "\u{e0e4}\u{e0e5}",
        #[cfg(feature = "stream-startup")]
        "L+R+Minus+Plus" => "\u{e0e4} + \u{e0e5} + \u{e0f0} + \u{e0ef}",
        "ZL/ZR" | "ZL / ZR" => "\u{e0e6}\u{e0e7}",
        "< >" | "Left/Right" => "\u{e0ed}\u{e0ee}",
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug)]
struct Hint<'a> {
    icons: &'static str,
    label: &'a str,
}

fn token(s: &str) -> &str {
    for key in ["ZL / ZR", "< >"] {
        if s.starts_with(key) {
            return key;
        }
    }
    s.split_once(' ').map_or(s, |(key, _)| key)
}

// Hints begin with the physical Back button, followed by its label. The
// controls are separated by at least two spaces. Only inspect key positions:
// text within a localized label, URL or backend notice is not a shortcut.
fn parse(page: &Page) -> Option<(Hint<'_>, Vec<Hint<'_>>)> {
    let mut rest = page.footer.as_str();
    if page.footer_status && !(rest.starts_with("A  ") || rest.starts_with("B  ")) {
        return None;
    }
    // Mouse mode leaves with Plus, since B is the host's Escape there.
    if !["A ", "B ", "+ "].iter().any(|k| rest.starts_with(k)) {
        return None;
    }
    let mut items = Vec::new();
    while !rest.is_empty() {
        let key = token(rest);
        let icons = legend(key, page.footer_swaps);
        if icons.is_none() || (page.footer_status && !items.is_empty()) || items.len() == 10 {
            items.push(Hint {
                icons: "",
                label: rest,
            });
            break;
        }
        let after = &rest[key.len()..];
        rest = after.trim_start_matches(' ');
        let label = if after.starts_with("  ")
            && matches!(key, "L/R" | "ZL/ZR" | "< >")
            && legend(token(rest), page.footer_swaps).is_some()
        {
            ""
        } else {
            let (label, tail) = rest.split_once("  ").unwrap_or((rest, ""));
            rest = tail.trim_start_matches(' ');
            label
        };
        items.push(Hint {
            icons: icons?,
            label,
        });
    }
    let back = items.remove(0);
    Some((back, items))
}

// The mouse strip draws its localized footer as one inline text run.
pub(crate) fn mouse_footer(page: &Page) -> String {
    let Some((back, items)) = parse(page) else {
        return page.footer.clone();
    };
    let mut text = format!("{} {}", back.icons, back.label);
    for item in items {
        text.push_str("   ");
        text.push_str(item.icons);
        text.push(' ');
        text.push_str(item.label);
    }
    text
}

// Original Borealis hints use 25.5px icons, 21.5px labels, an 8px inner
// margin and 16px side padding. Tighten spacing before shrinking text.
#[derive(Clone, Copy)]
struct Style {
    ink: crate::canvas::Color,
    icon: usize,
    label: usize,
    margin: usize,
    gap: usize,
}

fn styles(mode: Mode) -> [Style; 4] {
    [
        (26, 22, 8, 32),
        (26, 22, 8, 20),
        (24, 20, 6, 14),
        (21, 18, 5, 10),
    ]
    .map(|(icon, label, margin, gap)| Style {
        ink: BLACK,
        icon: mode.scale(icon),
        label: mode.scale(label),
        margin: mode.scale(margin),
        gap: mode.scale(gap),
    })
}

impl Style {
    fn legend_width(self, text: &mut Text, hint: Hint<'_>) -> usize {
        text.run_width(hint.icons, self.icon)
            + if hint.icons.is_empty() || hint.label.is_empty() {
                0
            } else {
                self.margin
            }
    }
    fn width(self, text: &mut Text, items: &[Hint<'_>]) -> usize {
        items
            .iter()
            .map(|&item| self.legend_width(text, item) + text.run_width(item.label, self.label))
            .sum::<usize>()
            + self.gap * items.len().saturating_sub(1)
    }
    fn row(self, text: &mut Text, f: &mut Frame, r: Rect, items: &[Hint<'_>], right: bool) {
        if items.is_empty() {
            return;
        }
        let Rect(mut x, y, width, height) = r;
        let total = self.width(text, items);
        let spare = width.saturating_sub(total);
        if right {
            x += spare;
        }
        // Reserve the button glyphs even when a translation needs ellipses.
        let fixed: usize = items
            .iter()
            .map(|&it| self.legend_width(text, it))
            .sum::<usize>()
            + self.gap * (items.len() - 1);
        let mut budget = width.saturating_sub(fixed);
        let mut wanted = total - fixed;
        for &item in items {
            let icons = self.legend_width(text, item);
            let natural = text.run_width(item.label, self.label);
            let label = if wanted > budget {
                natural * budget / wanted
            } else {
                natural
            };
            text.draw_run(
                f,
                Rect(x, y, icons, height),
                item.icons,
                self.icon,
                self.ink,
            );
            text.draw_run(
                f,
                Rect(x + icons, y, label, height),
                item.label,
                self.label,
                self.ink,
            );
            budget -= label;
            wanted -= natural;
            x += icons + label + self.gap;
        }
    }
}

// Settings keep bare dialog labels and already put physical buttons in the
// footer. Maintenance actions can deliberately require X or Y instead of A.
fn settings_keys<'a>(footer: &'a str, cancel: &str) -> Option<[&'a str; 2]> {
    let (back, rest) = footer.split_once(' ')?;
    let actions = rest.strip_prefix(cancel)?.strip_prefix("  ")?;
    let accept = token(actions.trim_start());
    matches!((back, accept), ("A" | "B", "A" | "B" | "X" | "Y")).then_some([back, accept])
}

fn confirmation_hints<'a>(page: &Page, dialog: &'a Confirmation) -> [Hint<'a>; 2] {
    let keys = settings_keys(&page.footer, &dialog.cancel);
    let [back, accept] = keys.unwrap_or(["B", "A"]);
    [
        (back, dialog.cancel.as_str()),
        (accept, dialog.accept.as_str()),
    ]
    .map(|(key, label)| {
        // Browser captions retain their logical prefix through localization.
        let label = if keys.is_some() {
            label
        } else if label == key {
            ""
        } else {
            label
                .strip_prefix(key)
                .and_then(|tail| tail.strip_prefix(' '))
                .map_or(label, str::trim_start)
        };
        Hint {
            icons: legend(key, page.footer_swaps).unwrap(),
            label,
        }
    })
}

pub(crate) fn confirmation(text: &mut Text, f: &mut Frame, page: &Page, dialog: &Confirmation) {
    let mode = f.mode();
    let third = page.save_touch.then(|| {
        let label = page
            .footer
            .rsplit_once("  - ")
            .map_or("", |(_, label)| label);
        (
            THIRD_ANSWER,
            Hint {
                icons: legend("-", page.footer_swaps).unwrap(),
                label,
            },
        )
    });
    for (r, hint) in [CANCEL, ACCEPT]
        .into_iter()
        .zip(confirmation_hints(page, dialog))
        .chain(third)
    {
        let Rect(x, y, w, h) = f.physical(r.inset(14));
        let mut style = Style {
            ink: ink(page),
            icon: mode.scale(26),
            label: mode.scale(22),
            margin: mode.scale(10),
            gap: 0,
        };
        let items = &[hint];
        for size in [24, 22, 20, 18] {
            if style.width(text, items) <= w {
                break;
            }
            style.label = mode.scale(size);
        }
        let pad = w.saturating_sub(style.width(text, items)) / 2;
        style.row(text, f, Rect(x + pad, y, w - pad, h), items, false);
    }
}

fn ink(page: &Page) -> crate::canvas::Color {
    crate::render::text_color(page.theme)
}

pub(crate) fn draw(text: &mut Text, frame: &mut Frame, page: &Page) {
    let (bounds, back_end) = if page.layout == Layout::Overlay {
        (Rect(62, 615, 460, 60), 184)
    } else {
        (Rect(48, 650, 1184, 66), BACK.0 + BACK.2)
    };
    let Some((back, items)) = parse(page) else {
        let size = text.fit(frame, bounds.2, &page.footer, &[26, 24, 21, 19, 17]);
        text.draw(frame, bounds, &page.footer, size, ink(page));
        return;
    };
    let mode = frame.mode();
    let Rect(x, y, width, height) = frame.physical(bounds);
    let left = Rect(x, y, mode.scale(back_end) - x, height);
    let styles = styles(mode).map(|style| Style {
        ink: ink(page),
        ..style
    });
    let small = styles[styles.len() - 1];
    let back = &[back];
    // A long Back caption takes more of the line rather than shrinking alone.
    if styles[0].width(text, back) > left.2 {
        for style in styles {
            let start = x + style.width(text, back) + mode.scale(8);
            let area = Rect(start, y, (x + width).saturating_sub(start), height);
            if style.width(text, &items) <= area.2 {
                style.row(text, frame, Rect(x, y, area.0 - x, height), back, false);
                return style.row(text, frame, area, &items, true);
            }
        }
    }
    styles
        .iter()
        .find(|s| s.width(text, back) <= left.2)
        .unwrap_or(&small)
        .row(text, frame, left, back, false);

    let start = mode.scale(back_end + 8);
    let area = Rect(start, y, x + width - start, height);
    for style in styles {
        if style.width(text, &items) <= area.2 {
            style.row(text, frame, area, &items, true);
            return;
        }
    }
    // A keyboard or a long locale can have more controls than the narrow
    // overlay can hold on one line. Keep every key and label together.
    if items.len() < 2 {
        return small.row(text, frame, area, &items, true);
    }
    let split = items.len().div_ceil(2);
    let (top, bottom) = items.split_at(split);
    for style in styles {
        if style.width(text, top).max(style.width(text, bottom)) <= area.2 {
            let h = height / 2;
            style.row(text, frame, Rect(start, y, area.2, h), top, true);
            style.row(text, frame, Rect(start, y + h, area.2, h), bottom, true);
            return;
        }
    }
    // For longer keyboard translations, an extra line is preferable to
    // abbreviating every action. Stay inside the existing touch strip.
    let compact = Style {
        icon: mode.scale(18),
        label: mode.scale(17),
        ..small
    };
    let h = height / 3;
    for (line, row) in items.chunks(items.len().div_ceil(3)).enumerate() {
        compact.row(text, frame, Rect(start, y + line * h, area.2, h), row, true);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Labels};

    fn page(footer: &str) -> Page {
        let mut page = Page::text("", "");
        page.theme = crate::Theme::Pink;
        page.footer = footer.into();
        page
    }

    #[test]
    fn compact_footer_fits_in_one_row_at_full_size() {
        let p = page("B Tabs  L/R Sections  < > Adjust  A Edit  + Save");
        let (back, items) = parse(&p).unwrap();
        assert_eq!(items[0].label, "Sections");
        assert_eq!(items[1].label, "Adjust");
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut text = Text::default();
            let style = styles(mode)[0];
            assert!(style.width(&mut text, &[back]) <= mode.scale(BACK.0 + BACK.2 - 48));
            assert!(style.width(&mut text, &items) <= mode.scale(1232 - BACK.0 - BACK.2 - 8));
        }
    }

    #[test]
    fn mouse_footer_uses_physical_glyphs_and_preserves_localized_labels() {
        assert_eq!(
            mouse_footer(&page("B Back   X Keyboard")),
            "\u{e0e1} Back   \u{e0e2} Keyboard"
        );
        assert_eq!(
            mouse_footer(&page("A Retour   Y Clavier")),
            "\u{e0e0} Retour   \u{e0e3} Clavier"
        );
        assert_eq!(mouse_footer(&page("Send failed")), "Send failed");
        assert_eq!(
            mouse_footer(&page("+ Exit   X Keyboard")),
            "\u{e0ef} Exit   \u{e0e2} Keyboard"
        );
    }

    #[test]
    fn bundled_font_contains_borealis_hint_icons() {
        let mut labels = Labels::default();
        let keys = [
            "A", "B", "X", "Y", "L3", "R3", "+", "−", "L/R", "ZL/ZR", "< >",
        ];
        for key in keys {
            assert!(
                labels.supports(legend(key, [false; 2]).unwrap(), 27),
                "{key}"
            );
        }
    }

    #[test]
    fn localized_logical_and_physical_key_captions_match() {
        let mut logical = page("B  戻る    A  選択    Y  A ou B    X  追加    ZL / ZR  タブ");
        logical.footer_swaps = [true; 2];
        let physical = page("A 戻る   B 選択   X A ou B   Y 追加   ZL/ZR タブ");
        for p in [&logical, &physical] {
            let (back, actions) = parse(p).unwrap();
            assert_eq!(back.icons, "\u{e0e0}");
            assert_eq!(back.label, "戻る");
            assert_eq!(actions.len(), 4);
            assert_eq!(actions[0].icons, "\u{e0e1}");
            assert_eq!(actions[1].icons, "\u{e0e2}");
            assert_eq!(actions[1].label, "A ou B");
            assert_eq!(actions[2].icons, "\u{e0e3}");
            assert_eq!(actions[3].icons, "\u{e0e6}\u{e0e7}");
            assert_eq!(actions[3].label, "タブ");
        }
        let settings = page("B Annuler  L/R  < >  A Modifier  + Confirmer");
        let (_, actions) = parse(&settings).unwrap();
        assert_eq!(actions.len(), 4);
        assert_eq!(actions[0].label, "");
        assert_eq!(actions[1].icons, "\u{e0ed}\u{e0ee}");
        assert_eq!(actions[2].label, "Modifier");
        assert_eq!(actions[3].icons, "\u{e0ef}");
    }

    #[test]
    fn confirmation_keeps_physical_settings_keys_and_maps_logical_browser_keys_once() {
        let mut p = page("");
        let mut dialog = Confirmation {
            message: String::new(),
            cancel: "B  Annuler".into(),
            accept: "A  Confirmer".into(),
        };
        for (swap, expected) in [
            (false, ["\u{e0e1}", "\u{e0e0}"]),
            (true, ["\u{e0e0}", "\u{e0e1}"]),
        ] {
            p.footer_swaps = [swap, true];
            let hints = confirmation_hints(&p, &dialog);
            assert_eq!(hints.map(|h| h.icons), expected);
            assert_eq!(hints.map(|h| h.label), ["Annuler", "Confirmer"]);
        }
        dialog.cancel = "戻る".into();
        dialog.accept = "A ou B".into();
        for (key, icon) in [("B", "\u{e0e1}"), ("X", "\u{e0e2}"), ("Y", "\u{e0e3}")] {
            let p = page(&format!("A 戻る    {key} A ou B"));
            let [back, accept] = confirmation_hints(&p, &dialog);
            assert_eq!((back.icons, back.label), ("\u{e0e0}", "戻る"));
            assert_eq!((accept.icons, accept.label), (icon, "A ou B"));
        }
    }

    #[test]
    fn cancel_status_uses_one_physical_glyph_in_both_modes() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut text = Text::default();
            for (swap, expected) in [(false, "\u{e0e1}"), (true, "\u{e0e0}")] {
                let mut p = page("B  Annuler       Recherche d’hôtes…");
                p.footer_status = true;
                p.footer_swaps = [swap, false];
                let (back, actions) = parse(&p).unwrap();
                assert_eq!((back.icons, back.label), (expected, "Annuler"));
                assert_eq!(actions.len(), 1);
                assert_eq!(
                    (actions[0].icons, actions[0].label),
                    ("", "Recherche d’hôtes…")
                );
                let mut actual = Frame::new(mode);
                actual.rgba_mut().fill(255);
                draw(&mut text, &mut actual, &p);
                let mut icon = Frame::new(mode);
                icon.rgba_mut().fill(255);
                let style = styles(mode)[0];
                let Rect(x, y, _, height) = icon.physical(Rect(48, 650, 1184, 66));
                let width = text.run_width(expected, style.icon);
                text.draw_run(
                    &mut icon,
                    Rect(x, y, width, height),
                    expected,
                    style.icon,
                    BLACK,
                );
                let stride = mode.dimensions().0 * 4;
                let mut ink = false;
                for row in y..y + height {
                    let start = row * stride + x * 4;
                    let end = start + width * 4;
                    ink |= icon.rgba()[start..end].iter().any(|&v| v != 255);
                    assert_eq!(actual.rgba()[start..end], icon.rgba()[start..end]);
                }
                assert!(ink);
            }
        }
    }

    #[test]
    fn status_remainder_is_not_scanned_for_actions() {
        let mut status = page("B  Back       A  host called X   B  Back");
        status.footer_status = true;
        let (_, actions) = parse(&status).unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].icons, "");
        assert_eq!(actions[0].label, "A  host called X   B  Back");
        status.footer = "A server named B".into();
        assert!(parse(&status).is_none());
        assert!(parse(&page("Loading applications...    B  Cancel")).is_none());
        assert!(parse(&page(
            "Tap above to close    Controller and USB input stay in game"
        ))
        .is_none());
    }

    #[test]
    fn action_ink_stays_beyond_the_back_touch_target_in_both_modes() {
        let mut text = Text::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut f = Frame::new(mode);
            let stride = mode.dimensions().0 * 4;
            for (layout, bounds, boundary) in [
                (Layout::List, Rect(48, 650, 1184, 66), 181),
                (Layout::Overlay, Rect(62, 615, 460, 60), 184),
            ] {
                let mut p = page("A Zurück    B Eingabe    Y Löschen    X Leerzeichen    L/R Cursor    + Sprache    ZL Schreiben");
                p.layout = layout;
                let original = p.footer.clone();
                f.rgba_mut().fill(255);
                draw(&mut text, &mut f, &p);
                assert_eq!(p.footer, original);
                assert_eq!(p.hit_test(bounds.0, bounds.1), Some(Action::Back));
                assert_eq!(p.hit_test(boundary, bounds.1), None);
                let ink = |x1, x2| {
                    f.rgba()
                        .chunks_exact(stride)
                        .skip(mode.scale(bounds.1))
                        .take(mode.scale(bounds.3))
                        .any(|line| {
                            line[mode.scale(x1) * 4..mode.scale(x2) * 4]
                                .iter()
                                .any(|v| *v != 255)
                        })
                };
                assert!(ink(bounds.0, boundary));
                assert!(!ink(boundary, boundary + 8));
                assert!(ink(bounds.0 + bounds.2 - 20, bounds.0 + bounds.2));
                assert!(!ink(bounds.0 + bounds.2, 1280));
            }
        }
    }
}
