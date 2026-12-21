use crate::{Key, Keyboard, Layout};
use Key::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Key(Key),
    SwitchPage,
    SelectLocale,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Button {
    pub action: Action,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub margin_left: f32,
    pub margin_right: f32,
    pub toggle: bool,
}

impl Button {
    fn new(action: Action, width: f32) -> Self {
        Self {
            action,
            width,
            height: 56.,
            font_size: 21.,
            margin_left: 4.,
            margin_right: 4.,
            toggle: false,
        }
    }
    fn key(key: Key, width: f32) -> Self {
        Self::new(Action::Key(key), width)
    }
    fn toggle(key: Key, width: f32) -> Self {
        Self {
            toggle: true,
            ..Self::key(key, width)
        }
    }
    pub fn label(self, kb: &Keyboard) -> &'static str {
        match self.action {
            Action::Key(key) => kb.label(key),
            Action::SwitchPage if kb.layout() == Layout::Compact => "123",
            Action::SwitchPage => "ABC",
            Action::SelectLocale => "\u{e01d}",
        }
    }
}

fn characters(keys: &[Key], width: f32) -> Vec<Button> {
    keys.iter()
        .map(|&k| Button {
            font_size: 27.,
            ..Button::key(k, width)
        })
        .collect()
}

const FUNCTION_KEYS: [Key; 13] = [Escape, F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
const NUMBER_KEYS: [Key; 11] = [
    Oem3, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9, Digit0,
];
const TOP: [Key; 10] = [Q, W, E, R, T, Y, U, I, O, P];
const MIDDLE: [Key; 9] = [A, S, D, F, G, H, J, K, L];
const BOTTOM: [Key; 7] = [Z, X, C, V, B, N, M];

// Leave the letter, digit and modifier touch targets in place.
fn function_row(delete: bool) -> Vec<Button> {
    let mut row = FUNCTION_KEYS.map(|k| Button::key(k, 56.)).to_vec();
    for key in row.iter_mut().step_by(4) {
        key.margin_right = 12.;
    }
    row.extend([Home, End, PageUp, PageDown].map(|key| Button::key(key, 70.)));
    if delete {
        row.push(Button::key(Delete, 74.));
    }
    row
}

fn compact_rows(numbers: bool) -> Vec<Vec<Button>> {
    let (first, second) = if numbers {
        let mut row = characters(&NUMBER_KEYS, 73.7);
        row.extend(characters(&[Oem5], 73.7));
        (function_row(false), row)
    } else {
        (characters(&TOP, 90.), characters(&MIDDLE, 90.))
    };
    let mut third = vec![Button {
        margin_right: 24.,
        ..Button::toggle(RightShift, 120.)
    }];
    if numbers {
        third.extend(characters(
            &[Period, Comma, Oem1, Oem2, Oem7, Oem4, Oem6, Minus, Plus],
            68.25,
        ));
    } else {
        third.extend(characters(&BOTTOM, 90.));
    }
    third.push(Button {
        margin_left: 24.,
        ..Button::key(if numbers { Delete } else { Backspace }, 120.)
    });
    let fourth = vec![
        Button::new(Action::SwitchPage, 120.),
        Button::key(if numbers { Tab } else { Win }, 120.),
        Button::new(Action::SelectLocale, 80.),
        Button::key(Space, 384.),
        Button::toggle(RightCtrl, 120.),
        if numbers {
            Button::toggle(AltGr, 120.)
        } else {
            Button::key(Enter, 120.)
        },
    ];
    vec![first, second, third, fourth]
}

fn full_rows(ansi: bool) -> Vec<Vec<Button>> {
    let functions = function_row(true);
    let mut digits = characters(&NUMBER_KEYS, 74.);
    digits.extend(characters(&[Minus, Plus], 74.));
    digits.push(Button::key(Backspace, 120.));
    let mut top = vec![Button::key(Tab, 120.)];
    top.extend(characters(&TOP, 74.));
    top.extend(characters(&[Oem4, Oem6, Oem5], 74.));
    let mut middle = vec![Button::key(CapsLock, 138.)];
    middle.extend(characters(&MIDDLE, 74.));
    middle.extend(characters(&[Oem1, Oem7], 74.));
    middle.push(Button::key(Enter, 138.));
    let mut bottom = vec![Button::toggle(LeftShift, if ansi { 220. } else { 138. })];
    if !ansi {
        bottom.extend(characters(&[Iso], 74.));
    }
    bottom.extend(characters(&BOTTOM, 74.));
    bottom.extend(characters(&[Comma, Period, Oem2], 74.));
    bottom.push(Button::toggle(RightShift, 138.));
    let mut controls = vec![
        Button::toggle(LeftCtrl, 74.),
        Button::toggle(Win, 74.),
        Button::toggle(LeftAlt, 74.),
        Button::key(Space, 366.),
        Button::toggle(AltGr, 74.),
        Button::toggle(RightCtrl, 74.),
        Button::new(Action::SelectLocale, 74.),
    ];
    controls.extend([Left, Up, Down, Right].map(|k| Button::key(k, 74.)));
    vec![functions, digits, top, middle, bottom, controls]
}

impl Keyboard {
    /// Rebuild when the page or locale changes. Compact Plus switches
    /// between US ANSI and the ISO key left of Z.
    pub fn rows(&self) -> Vec<Vec<Button>> {
        match self.layout() {
            Layout::Compact => compact_rows(false),
            Layout::Numpad => compact_rows(true),
            Layout::Full => full_rows(false),
            Layout::CompactPlus => {
                let mut rows = full_rows(self.locale() == 0);
                for button in rows.iter_mut().flatten() {
                    button.height = 48.;
                }
                rows
            }
        }
    }

    pub fn switch_page(&mut self) -> bool {
        self.layout = match self.layout {
            Layout::Compact => Layout::Numpad,
            Layout::Numpad => Layout::Compact,
            _ => return false,
        };
        // Preserve only shared sticky keys. Hidden AltGr must not stay down.
        for key in Key::ALL {
            if !matches!(key, RightShift | RightCtrl) {
                self.release(key);
            }
        }
        true
    }
}

/// Match the proportional focus transfer between rows of different lengths.
pub fn vertical_focus(column: usize, from_count: usize, to_count: usize) -> Option<usize> {
    if from_count <= 1 || to_count == 0 {
        return None;
    }
    let src = from_count - 1;
    Some(((column.min(src) as f64 / src as f64) * (to_count - 1) as f64).round() as usize)
}
