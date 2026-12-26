//! Shared Aria styles. Keep interactive geometry stable as focus moves.
//! All sizes are logical pixels. Windows applies the display scale.
use gpui::{Div, FontWeight, Styled, div, prelude::*, px, rgb};
use std::borrow::Cow;

pub const BG: u32 = 0x15161b;
pub const RAIL: u32 = 0x1c1d23;
pub const PANEL: u32 = 0x212229;
pub const LINE: u32 = 0x33353e;
pub const TEXT: u32 = 0xf3f2f7;
pub const SECONDARY: u32 = 0xced0da;
pub const MUTED: u32 = 0xa6a9ba;
pub const ACCENT: u32 = 0xc2b5ff;
pub const SELECTED: u32 = 0x353047;
pub const HOVER: u32 = 0x2b2d37;
pub const PRESSED: u32 = 0x48405c;
pub const KEY_HOVER: u32 = 0x424450;
pub const PRIMARY_HOVER: u32 = 0xd4cbff;
pub const TARGET: f32 = 48.;

pub const FONT: &str = "Figtree";
/// Text size and line height. The scale follows Nightjar's design tokens.
pub type Type = (f32, f32);
pub const HERO: Type = (32., 38.);
pub const TITLE: Type = (28., 34.);
pub const DIALOG: Type = (22., 28.);
pub const SECTION: Type = (18., 24.);
pub const BODY: Type = (16., 22.);
pub const CONTROL: Type = (15., 20.);
pub const SUB: Type = (14., 19.);
pub const CAPTION: Type = (12., 16.);

/// Corners: small parts, controls, groups of rows, floating panels.
pub const INSET: f32 = 8.;
pub const CONTROL_RADIUS: f32 = 12.;
pub const GROUP_RADIUS: f32 = 18.;
pub const PANEL_RADIUS: f32 = 24.;

/// Lines stay readable on wide windows.
pub const FORM_WIDTH: f32 = 720.;
pub const PAGE_WIDTH: f32 = 1120.;

pub fn fonts() -> Vec<Cow<'static, [u8]>> {
    [
        &include_bytes!("fonts/Figtree-Regular.ttf")[..],
        &include_bytes!("fonts/Figtree-SemiBold.ttf")[..],
        &include_bytes!("fonts/Figtree-Bold.ttf")[..],
    ]
    .map(Cow::Borrowed)
    .into()
}

pub trait AriaStyle: Styled {
    fn aria_type(self, (size, line): Type) -> Self {
        self.text_size(px(size)).line_height(px(line))
    }

    fn aria_heading(self, scale: Type) -> Self {
        self.aria_type(scale).font_weight(FontWeight::BOLD)
    }

    fn aria_text(self) -> Self {
        self.aria_type(CONTROL).font_weight(FontWeight::SEMIBOLD)
    }

    fn aria_caption(self) -> Self {
        self.aria_type(SUB).text_color(rgb(MUTED))
    }

    fn aria_surface(self) -> Self {
        self.rounded(px(PANEL_RADIUS))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
    }

    fn aria_control(self) -> Self {
        self.min_h(px(TARGET))
            .min_w(px(TARGET))
            .rounded(px(CONTROL_RADIUS))
    }

    fn aria_focus(self, focused: bool, surface: u32) -> Self {
        self.border_1()
            .border_color(rgb(if focused { ACCENT } else { surface }))
            .bg(rgb(if focused { SELECTED } else { surface }))
    }
}
impl<T: Styled> AriaStyle for T {}

pub fn key_hint(key: &'static str) -> Div {
    div()
        .flex_none()
        .px_2()
        .py(px(2.))
        .rounded(px(INSET))
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(PANEL))
        .aria_type(CAPTION)
        .text_color(rgb(SECONDARY))
        .child(key)
}
